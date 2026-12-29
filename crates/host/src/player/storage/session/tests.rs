//! Two independent C entry points consume the same API as a loaded DLL.
//! The engine side supplies in-memory sections. No game or LSV is involved.
use super::*;
use crate::player::{Services, initialize, localization::Messages, open_context};
use crate::storage::tests::Profile;
use gatekit_game::packages;
use sdk::{Api, Client};
use std::{cell::RefCell, path::Path, sync::Arc};

const FULL: u64 = sdk::CAN_INPUT | sdk::CAN_WORLD | sdk::CAN_SAVE;

#[test]
fn closing_admission_does_not_release_packages_before_binding_completion() -> io::Result<()> {
    for inside in [false, true] {
        let home = Profile::new();
        let run = session(&home, FULL)?;
        run.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
        let terminal = || {
            PROBE.with_borrow(|p| {
                p.events
                    .iter()
                    .filter(|e| matches!(e.1, sdk::WORLD_LEAVE | sdk::SHUTDOWN))
                    .map(|e| (e.0, e.1))
                    .collect::<Vec<_>>()
            })
        };
        run.transition(0, |_| {
            run.close_admission();
            assert_eq!(run.extension_world(), 0);
            if inside {
                run.shutdown();
            }
            assert!(terminal().is_empty());
            Ok(())
        })?;
        assert!(
            run.transition::<()>(0, |_| panic!("late delivery"))
                .is_err()
        );
        if !inside {
            assert!(terminal().is_empty());
            run.shutdown();
        }
        run.shutdown();
        assert_eq!(
            terminal(),
            [
                (0, sdk::WORLD_LEAVE),
                (1, sdk::WORLD_LEAVE),
                (1, sdk::SHUTDOWN),
                (0, sdk::SHUTDOWN),
            ]
        );
    }
    Ok(())
}

#[test]
fn native_query_window_tracks_owner_without_developer_mode() -> io::Result<()> {
    use sdk::inapi::Error;
    let mut fixture = world::tests::Fixture::local();
    let running = fixture.phase(18);
    let session = Session::new(vec![], sdk::CAN_WORLD).with_world(Some(fixture.provider), None);
    let update = |sample, interrupted| {
        session.changed(|| {
            Some(world::Change {
                sample,
                interrupted,
                resumed: world::Resume::None,
            })
        })
    };
    assert!(matches!(session.client_view(), Err(Error::NoWorld)));
    update(running, false)?;
    let first = session.client_view().unwrap();
    assert_eq!(first.0, 1);
    // Query from an admitted owner callback without holding the phase lock.
    session.transition(sdk::CAN_WORLD, |_| {
        assert!(session.phase.try_lock().is_ok());
        assert!(session.client_view().unwrap() == first);
        Ok(())
    })?;
    let busy = session.observed.lock().unwrap();
    update(running, true)?;
    drop(busy);
    assert!(matches!(session.client_view(), Err(Error::Unavailable)));
    session.refresh_world(false);
    let next = session.client_view().unwrap();
    assert_eq!(next.0, 2);
    assert!(next != first);
    update(None, false)?;
    assert!(matches!(session.client_view(), Err(Error::NoWorld)));
    Ok(())
}

const CAMPAIGN: &str = "aaaaaaaa-1234-1234-1234-123456789abc";
use sdk::storage::{Schema, Scope};
pub(super) const SCHEMA: Schema<'static> = Schema {
    key: "test",
    id: "state",
    encoding: "raw",
    public: false,
    digest: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
};

pub(super) fn read_save(client: Client, g: u64) -> Option<Vec<u8>> {
    client
        .load(Scope::Save(g), SCHEMA)
        .ok()
        .map(Option::unwrap_or_default)
}

fn foreign(owner: &str, key: &str) -> gatekit_packages::storage::Frame {
    use gatekit_packages::storage::{Frame, Record, Visibility};
    Frame::new(
        Record {
            owner: owner.into(),
            key: key.into(),
            visibility: Visibility::Internal,
            schema_id: "opaque".into(),
            schema_digest: "b".repeat(64),
            encoding: "opaque".into(),
        },
        b"future",
    )
    .unwrap()
}

#[derive(Default)]
struct Probe {
    clients: [Option<Client>; 2],
    edits: [Option<Vec<u8>>; 2],
    restored: [Option<Vec<u8>>; 2],
    staged: [bool; 2],
    events: Vec<(usize, u32, u64, u64)>,
    titles: Vec<(usize, u64, String)>,
}

thread_local! {
    static PROBE: RefCell<Probe> = RefCell::default();
}

unsafe extern "C" fn init<const I: usize>(api: *const Api) -> i32 {
    let Some(client) = (unsafe { Client::new(api) }) else {
        return 1;
    };
    PROBE.with_borrow_mut(|p| p.clients[I] = Some(client));
    if client.supports(sdk::CAN_LOCALIZE)
        && (client.locale().as_deref() != Some("ru")
            || client.i18n("gatekit/arcana/mod.title").as_deref() != Some("Магия")
            || !client.subscribe(sdk::CATALOG_CHANGED, receive::<I>))
    {
        return 3;
    }
    for kind in [
        sdk::READY,
        sdk::WORLD_ENTER,
        sdk::WORLD_LEAVE,
        sdk::RESEARCH,
        sdk::BEFORE_SAVE,
        sdk::AFTER_SAVE,
        sdk::SHUTDOWN,
    ] {
        let expected = match kind {
            sdk::BEFORE_SAVE | sdk::AFTER_SAVE => client.supports(sdk::CAN_SAVE),
            sdk::WORLD_ENTER | sdk::WORLD_LEAVE => client.supports(sdk::CAN_WORLD),
            sdk::RESEARCH => client.supports(sdk::CAN_WORLD | sdk::CAN_RESEARCH),
            _ => true,
        };
        if client.subscribe(kind, receive::<I>) != expected {
            return 2;
        }
    }
    // The second observer wants input in every world and the menu.
    i32::from(I == 1 && !client.subscribe(sdk::KEY_DOWN, receive::<I>))
}

unsafe extern "C" fn receive<const I: usize>(event: *const Event) {
    let Some(e) = (unsafe { event.as_ref() }) else {
        return;
    };
    PROBE.with_borrow_mut(|p| {
        let Some(client) = p.clients[I] else { return };
        p.events.push((I, e.kind, e.generation, e.value));
        match e.kind {
            sdk::CATALOG_CHANGED => {
                let title = client.i18n("gatekit/arcana/mod.title").unwrap_or_default();
                p.titles.push((I, e.value, title));
            }
            sdk::WORLD_ENTER => {
                p.restored[I] = read_save(client, e.generation);
                if I == 0 && e.generation == 1 {
                    client.subscribe(sdk::KEY_DOWN, receive::<I>);
                }
            }
            sdk::BEFORE_SAVE => {
                p.staged[I] = p.edits[I].as_ref().is_some_and(|data| {
                    client
                        .store(Scope::Save(e.generation), SCHEMA, Some(data))
                        .is_ok()
                });
            }
            sdk::KEY_DOWN if e.value == 9 => {
                client.unsubscribe(sdk::KEY_DOWN);
            }
            _ => {}
        }
    });
}

pub(super) fn session(home: &Profile, caps: u64) -> io::Result<Session> {
    PROBE.replace(Probe::default());
    let examples = crate::player::samples::examples();
    let mut plugins = vec![];
    let services = Arc::new(Services {
        storage: Arc::new(Hub::open(&home.0)),
        ..Services::fixture()
    });
    if caps & sdk::CAN_LOCALIZE != 0 {
        let pkg = packages::verify(&examples.join("resources"))?;
        services
            .localization
            .publish(Messages::load("ru", std::iter::once(&pkg))?)?;
    }
    for (folder, entry) in [
        ("data", init::<0> as sdk::Init),
        ("resources", init::<1> as sdk::Init),
    ] {
        // Open an actual pinned package for each namespace and bind the two
        // test initializers directly instead of running the examples.
        let pkg = packages::verify(&examples.join(folder))?;
        let ctx = open_context(&pkg, &home.0, services.clone(), caps)?;
        initialize(ctx, entry)?;
        plugins.push(ctx);
    }
    let session = Session::new(plugins, caps);
    session.ready();
    Ok(session)
}

pub(super) fn clients() -> [Client; 2] {
    PROBE.with_borrow(|p| p.clients.map(Option::unwrap))
}

#[test]
fn native_wake_can_rearm_and_expires_before_owner_retirement() -> io::Result<()> {
    use sdk::inapi::{Error, ReactionCursor};
    thread_local! { static REARMED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
    unsafe extern "C" fn first(event: *const Event) {
        let Some(event) = (unsafe { event.as_ref() }) else {
            return;
        };
        if (event.kind, event.generation, event.value) == (sdk::INAPI_WAKE, 1, 17) {
            REARMED.set(clients()[0].subscribe(sdk::INAPI_WAKE, receive::<0>));
        }
    }
    let home = Profile::new();
    let run = session(&home, FULL)?;
    run.enter(1, Role::Host, None, Sections::new())?;
    let ctx = run.plugins[0];
    let request = Request {
        cursor: ReactionCursor {
            world: 1,
            session: 42,
            id: 1,
            position: 0,
        },
        key: sdk::INAPI_HEALTH_NEXT,
        token: 17,
    };
    assert!(!clients()[0].subscribe(sdk::INAPI_WAKE, first));
    assert_eq!(
        run.arm_wait(&ctx.id, request, |_| panic!()),
        Err(Error::Stale)
    );
    let mut signal = None;
    ctx.call(sdk::KEY_DOWN, 1, || {
        assert!(clients()[0].subscribe(sdk::INAPI_WAKE, first));
        assert_eq!(
            run.arm_wait(&run.plugins[1].id, request, |_| panic!()),
            Err(Error::Stale)
        );
        assert_eq!(
            run.arm_wait(&ctx.id, request, |value| {
                signal = Some(value);
                Ok(false)
            }),
            Ok(false)
        );
    });
    run.refresh_world(false);
    assert!(!REARMED.get());
    signal.unwrap().notify();
    run.refresh_world(false);
    assert!(REARMED.get());
    ctx.call(sdk::INAPI_WAKE, 1, || {
        assert_eq!(
            run.arm_wait(
                &ctx.id,
                Request {
                    token: 18,
                    ..request
                },
                |_| Ok(false)
            ),
            Ok(false)
        );
    });
    run.transition(sdk::CAN_WORLD, |_| {
        // Shutdown during an admitted callback completes after return.
        run.shutdown();
        assert!(ctx.active.load(Ordering::Acquire));
        Ok(())
    })?;
    assert!(!ctx.active.load(Ordering::Acquire));
    assert!(!ctx.events.lock().unwrap().contains_key(&sdk::INAPI_WAKE));
    PROBE.with_borrow(|p| {
        let tail = p
            .events
            .iter()
            .filter(|e| e.0 == 0)
            .rev()
            .take(3)
            .copied()
            .collect::<Vec<_>>();
        assert_eq!(
            tail,
            [
                (0, sdk::SHUTDOWN, 0, 0),
                (0, sdk::WORLD_LEAVE, 1, 0),
                (0, sdk::INAPI_WAKE, 1, 18)
            ]
        );
    });
    Ok(())
}

#[test]
fn developer_observation_without_mods_rejects_replaced_roots_and_generations() -> io::Result<()> {
    let mut fixture = world::tests::Fixture::local();
    let original = fixture.phase(18).unwrap();
    fixture.server(false);
    let replaced = fixture.phase(18).unwrap();
    assert!(original != replaced);
    let run = Session::new(vec![], sdk::CAN_WORLD | sdk::CAN_RESEARCH)
        .with_world(Some(fixture.provider), None);
    assert!(run.inspectable());
    assert!(run.inspection(1, replaced).is_none());
    run.observe(|| Some(replaced))?;
    assert!(run.inspection(1, original).is_none());
    std::thread::scope(|scope| {
        scope
            .spawn(|| assert!(run.inspection(1, replaced).is_some()))
            .join()
            .unwrap();
    });
    run.observe(|| {
        assert!(run.inspection(1, replaced).is_none());
        None
    })?;
    assert!(run.inspection(1, replaced).is_none());
    run.observe(|| Some(replaced))?;
    assert!(run.inspection(1, replaced).is_none());
    assert!(run.inspection(2, replaced).is_some());
    run.shutdown();
    assert!(run.inspection(2, replaced).is_none());
    Ok(())
}

#[test]
fn research_reacquires_both_sides_even_before_a_save_notice_arrives() -> io::Result<()> {
    for saving in [false, true] {
        let home = Profile::new();
        let mut fixture = world::tests::Fixture::local();
        let observed = fixture.phase(18);
        assert!(observed.is_some_and(world::Sample::running));
        if saving {
            fixture.server(true);
        }
        let run =
            session(&home, FULL | sdk::CAN_RESEARCH)?.with_world(Some(fixture.provider), None);
        run.observe(|| observed)?;
        let target = run.research_target(&"a".repeat(32), "gatekit/palette")?;
        let selector = std::num::NonZeroU32::new(1).unwrap();
        assert_eq!(run.research(&target, selector).is_ok(), !saving);
        run.shutdown();
    }
    Ok(())
}

#[test]
fn research_delivers_once_to_one_native_subscriber_in_the_confirmed_world() -> io::Result<()> {
    let home = Profile::new();
    let session_id = "a".repeat(32);
    let id = "gatekit/palette";
    let plain = session(&home, FULL)?;
    plain.enter(1, Role::Host, None, Sections::new())?;
    assert!(plain.research_target(&session_id, id).is_err());
    plain.shutdown();

    let run = session(&home, FULL | sdk::CAN_RESEARCH)?;
    assert!(run.research_target(&session_id, id).is_err());
    run.enter(1, Role::Host, None, Sections::new())?;
    assert!(run.research_target(&session_id, "gatekit/absent").is_err());
    let target = run.research_target(&session_id, id)?;
    let selector = std::num::NonZeroU32::new(u32::MAX).unwrap();
    assert_eq!(target.generation, 1);
    assert_eq!(target.world, 1);
    assert_eq!(target.revision.len(), 64);
    assert_eq!(run.research(&target, selector)?, 1);
    let mut stale = target.clone();
    stale.revision = "b".repeat(64);
    assert!(run.research(&stale, selector).is_err());
    stale = target.clone();
    stale.generation += 1;
    assert!(run.research(&stale, selector).is_err());
    let wrong_thread = std::thread::scope(|scope| {
        scope
            .spawn(|| run.research(&target, selector))
            .join()
            .unwrap()
    });
    assert!(wrong_thread.is_err());
    run.prepare_save(1, 2)?;
    assert!(run.research_target(&session_id, id).is_err());
    assert!(run.research(&target, selector).is_err());
    run.finish_save(1, 2, false)?;
    run.enter(2, Role::Host, None, Sections::new())?;
    assert!(run.research(&target, selector).is_err());
    let current = run.research_target(&session_id, id)?;
    run.plugins[0].call(sdk::KEY_DOWN, 2, || {
        assert!(clients()[0].unsubscribe(sdk::RESEARCH));
    });
    assert!(run.research(&current, selector).is_err());
    run.enter(3, Role::Guest, None, Sections::new())?;
    assert!(run.research_target(&session_id, "gatekit/arcana").is_err());
    run.shutdown();
    assert!(run.research(&target, selector).is_err());
    PROBE.with_borrow(|p| {
        let deliveries: Vec<_> = p
            .events
            .iter()
            .filter(|e| e.1 == sdk::RESEARCH)
            .copied()
            .collect();
        assert_eq!(deliveries, [(0, sdk::RESEARCH, 1, u32::MAX.into())]);
    });
    Ok(())
}

#[test]
fn staged_locale_edits_commit_once_and_keep_the_last_valid_catalog() -> io::Result<()> {
    use crate::research::inspector::Inspector;
    use std::fs;
    let home = Profile::new();
    let running = session(&home, sdk::CAN_INPUT | sdk::CAN_LOCALIZE | sdk::CAN_WORLD)?;
    let [consumer, _] = clients();
    let id = "gatekit/arcana";
    let mut inspector = Inspector::new(gatekit_session::inspector::Identity {
        profile: "fixture".into(),
        session: "a".repeat(32),
        renderer: "dx11".into(),
        image: "b".repeat(64),
        pid: 1,
        created: 1,
        build: 1,
    })
    .unwrap();
    inspector.bind_catalog(running.catalog().unwrap());
    let watch = r#"watchText ["gatekit/arcana","mod.title"]"#;
    let title = inspector.line(watch).unwrap();
    assert_eq!(title["revision"], 1);
    assert_eq!(title["text"], "Магия");
    assert_eq!(title["language"], "ru");
    assert_eq!(inspector.take_label_change(), Some(Some(&title)));
    assert!(
        inspector
            .line(r#"watchText ["gatekit/arcana","nested/key"]"#)
            .is_err()
    );
    let original = crate::player::samples::examples().join("resources");
    let folder = home.0.join("ReloadCatalog").join(id);
    fs::create_dir_all(folder.join("Locales"))?;
    let files = [
        "manifest.toml",
        "Changes.toml",
        "Locales/en.json",
        "Locales/ru.json",
    ];
    for name in files {
        fs::copy(original.join(name), folder.join(name))?;
    }
    let ru = folder.join("Locales/ru.json");
    let text = fs::read_to_string(&ru)?;
    fs::write(&ru, text.replace("Магия", "Перевод"))?;
    let menu = {
        let _event = running.phase.lock().unwrap();
        running.stage_catalog(&home.0, id)?
    };
    running.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
    running.leave(1)?;
    assert!(running.publish_messages(menu.0, Some(menu.1)).is_err());
    let first = running.stage_catalog(&home.0, id)?;
    let stale = running.stage_catalog(&home.0, id)?;
    assert_eq!(
        consumer.i18n("gatekit/arcana/mod.title").as_deref(),
        Some("Магия")
    );
    assert_eq!(running.publish_messages(first.0, Some(first.1))?, 2);
    inspector.refresh_label();
    let changed = inspector.take_label_change().unwrap().unwrap();
    assert_eq!(changed["revision"], 2);
    assert_eq!(changed["text"], "Перевод");
    inspector.refresh_label();
    assert!(inspector.take_label_change().is_none());
    assert_eq!(
        consumer.i18n("gatekit/arcana/mod.title").as_deref(),
        Some("Перевод")
    );
    assert!(running.publish_messages(stale.0, Some(stale.1)).is_err());
    for invalid in ["{", r#"{"spells":{"learned":"{other}"}}"#] {
        fs::write(&ru, invalid)?;
        assert!(running.stage_catalog(&home.0, id).is_err());
        inspector.refresh_label();
        assert!(inspector.take_label_change().is_none());
        assert_eq!(
            consumer.i18n("gatekit/arcana/mod.title").as_deref(),
            Some("Перевод")
        );
    }
    PROBE.with_borrow(|probe| assert_eq!(probe.titles.len(), 4));
    let results = inspector.line("results").unwrap();
    assert_eq!(results["events"].as_array().unwrap().len(), 2);
    assert_eq!(results["events"][1]["event"], "catalogText");
    assert_eq!(results["events"][1]["details"]["text"], "Перевод");
    assert_eq!(inspector.line("watchText").unwrap()["watching"], false);
    assert_eq!(inspector.take_label_change(), Some(None));
    inspector.line(watch).unwrap();
    inspector.disconnect();
    assert_eq!(inspector.take_label_change(), Some(None));
    assert!(Inspector::offline().unwrap().line(watch).is_err());
    running.shutdown();
    for name in files {
        fs::remove_file(folder.join(name))?;
    }
    fs::remove_dir(folder.join("Locales"))?;
    fs::remove_dir(folder)?;
    fs::remove_dir(home.0.join("ReloadCatalog/gatekit"))?;
    fs::remove_dir(home.0.join("ReloadCatalog"))
}

#[test]
fn native_catalog_access_during_init_callbacks_and_after_shutdown() -> io::Result<()> {
    use gatekit_i18n::Catalog;
    use sdk::Gender::{Female, Neutral};

    let home = Profile::new();
    let run = session(&home, sdk::CAN_INPUT | sdk::CAN_LOCALIZE)?;
    let [other, owner] = clients();
    assert_eq!(
        owner
            .format(
                "spells.learned",
                &[("character", "Гейл".into()), ("spell", "Свет".into())]
            )
            .as_deref(),
        Some("Новое заклинание «Свет» у персонажа Гейл.")
    );
    assert!(
        owner
            .format(
                "spells.learned",
                &[
                    ("character", "Гейл".into()),
                    ("spell", "Свет".into()),
                    ("spell", "Тьма".into())
                ]
            )
            .is_none()
    );
    assert!(
        owner
            .format(
                "spells.learned",
                &[("character", "Гейл".into()), ("spell", f64::NAN.into())]
            )
            .is_none()
    );
    assert!(owner.i18n("bad/path").is_none());
    assert!(owner.game_text("missing").is_none());

    let mut next = Catalog::new("ru");
    next.add(
        "gatekit/arcana",
        "en",
        r#"
        {
            "mod":{"title":"Sample"},
            "label":"Name",
            "num":{"$plural":"n","other":"{n} other"},
            "notice":"{text} {size} {visible}",
            "variants":{"female.neutral":{"label":"Variant"}},
            "exports":{"label":{"version":2}}
        }
    "#,
    )
    .map_err(io::Error::other)?;
    next.add(
        "gatekit/arcana",
        "ru",
        r#"
        {
            "mod":{"title":"Пример"},
            "num":{"$plural":"n","few":"{n} few","other":"{n} other"}
        }
    "#,
    )
    .map_err(io::Error::other)?;
    next.add(
        "example/translation",
        "ru",
        r#"
        {"overrides":{"gatekit/arcana":{"mod":{"title":"Образец"}}}}
    "#,
    )
    .map_err(io::Error::other)?;
    run.publish_catalog(next)?;
    PROBE.with_borrow(|p| {
        assert_eq!(
            p.titles,
            [
                (0, 1, "Магия".into()),
                (1, 1, "Магия".into()),
                (0, 2, "Образец".into()),
                (1, 2, "Образец".into()),
            ]
        )
    });
    assert_eq!(
        other.i18n("gatekit/arcana/mod.title").as_deref(),
        Some("Образец")
    );
    assert_eq!(
        owner.format("num", &[("n", 22.into())]).as_deref(),
        Some("22 few")
    );
    let text = "я".repeat(400);
    assert_eq!(
        owner.format(
            "notice",
            &[
                ("visible", true.into()),
                ("size", 2.5.into()),
                ("text", text.as_str().into())
            ]
        ),
        Some(format!("{text} 2.5 true"))
    );
    let handle = other.handle("gatekit/arcana/label").unwrap();
    assert_eq!(owner.game_text(&handle).as_deref(), Some("Name"));
    assert_eq!(
        owner
            .format_variant("label", &[], Female, Neutral)
            .as_deref(),
        Some("Variant")
    );
    assert_eq!(
        owner.game_variant(&handle, Female, Neutral).as_deref(),
        Some("Variant")
    );
    assert!(run.publish_catalog(Catalog::new("de")).is_err());
    assert_eq!(owner.i18n("mod.title").as_deref(), Some("Образец"));
    run.shutdown();
    assert!(owner.locale().is_none());
    Ok(())
}

pub(super) fn edit(a: &[u8], b: &[u8]) {
    PROBE.with_borrow_mut(|p| p.edits = [Some(a.to_vec()), Some(b.to_vec())]);
}

fn restored(expected: [Option<&[u8]>; 2]) {
    PROBE.with_borrow(|p| {
        assert_eq!(
            [p.restored[0].as_deref(), p.restored[1].as_deref()],
            expected
        )
    });
}

pub(super) fn save_acknowledgements() -> Vec<(usize, u64)> {
    PROBE.with_borrow(|p| {
        p.events
            .iter()
            .filter(|e| e.1 == sdk::AFTER_SAVE)
            .map(|e| (e.0, e.3))
            .collect()
    })
}

#[test]
fn two_plugins_restore_each_selected_slot_and_only_acknowledge_matching_saves() -> io::Result<()> {
    let home = Profile::new();
    let run = session(&home, FULL)?;
    run.enter(1, Role::Host, None, Sections::new())?;
    restored([Some(b""), Some(b"")]);
    edit(b"actor A", b"layout X");
    let slot_a = run.prepare_save(1, 1)?;
    assert_eq!(slot_a.len(), 2);
    assert!(
        clients()[0]
            .store(Scope::Save(1), SCHEMA, Some(b"late"))
            .is_err()
    );
    assert!(run.prepare_save(1, 2).is_err());
    assert!(run.finish_save(1, 2, true).is_err());
    assert_eq!(read_save(clients()[0], 1), Some(vec![]));
    run.finish_save(1, 1, true)?;
    assert!(run.prepare_save(1, 1).is_err());
    edit(b"discard", b"discard");
    run.prepare_save(1, 2)?;
    run.finish_save(1, 2, false)?;
    assert_eq!(read_save(clients()[0], 1).as_deref(), Some(&b"actor A"[..]));
    edit(b"actor B", b"layout Y");
    let slot_b = run.prepare_save(1, 3)?;
    run.finish_save(1, 3, true)?;
    assert_eq!(
        save_acknowledgements(),
        [(0, 1), (1, 1), (0, 0), (1, 0), (0, 3), (1, 3)]
    );
    run.shutdown();
    let clean = Profile::new();
    let reload = session(&clean, FULL)?;
    reload.enter(1, Role::Host, Some(CAMPAIGN), slot_b.clone())?;
    restored([Some(b"actor B"), Some(b"layout Y")]);
    reload.enter(2, Role::Host, Some(CAMPAIGN), slot_a)?;
    restored([Some(b"actor A"), Some(b"layout X")]);
    reload.enter(3, Role::Host, Some(CAMPAIGN), slot_b)?;
    restored([Some(b"actor B"), Some(b"layout Y")]);
    reload.enter(4, Role::Host, Some(CAMPAIGN), Sections::new())?;
    restored([Some(b""), Some(b"")]);
    reload.shutdown();
    Ok(())
}

#[test]
fn a_stale_namespace_cannot_partially_publish_a_world_or_save() -> io::Result<()> {
    let home = Profile::new();
    let run = session(&home, FULL)?;
    run.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
    assert!(
        run.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())
            .is_err()
    );
    run.enter(2, Role::Host, Some(CAMPAIGN), Sections::new())?;
    edit(b"first", b"second");
    run.prepare_save(2, 1)?;
    run.finish_save(2, 1, true)?;
    edit(b"revised first", b"revised second");
    run.prepare_save(2, 2)?;
    run.storage.world.lock().unwrap().as_mut().unwrap().staged = None;
    assert!(run.finish_save(2, 2, true).is_err());
    assert_eq!(read_save(clients()[0], 2).unwrap(), b"first");
    assert_eq!(read_save(clients()[1], 2).unwrap(), b"second");
    PROBE.with_borrow(|p| {
        assert!(
            p.events
                .ends_with(&[(0, sdk::AFTER_SAVE, 2, 0), (1, sdk::AFTER_SAVE, 2, 0)])
        );
    });
    run.prepare_save(2, 3)?;
    run.finish_save(2, 3, true)?;
    assert_eq!(read_save(clients()[0], 2).unwrap(), b"revised first");
    run.shutdown();
    Ok(())
}

#[test]
fn world_change_aborts_inflight_save_preserves_unknown_sections_and_revokes_input() -> io::Result<()>
{
    let home = Profile::new();
    let run = session(&home, FULL)?;
    run.enter(1, Role::Host, None, Sections::new())?;
    run.key_down(7);
    edit(b"first", b"second");
    let mut foreign = run.prepare_save(1, 8)?;
    foreign[0] = self::foreign("gatekit/palette", "test");
    foreign.push(self::foreign("absent/plugin", "test"));
    run.enter(2, Role::Host, None, foreign.clone())?;
    restored([None, Some(b"second")]);
    assert!(run.leave(1).is_err());
    assert!(run.finish_save(1, 8, true).is_err());
    edit(b"ignored", b"changed");
    let next = run.prepare_save(2, 1)?;
    assert_eq!(next[2], foreign[2]);
    assert_eq!(next[0], foreign[0]);
    assert_ne!(next[1], foreign[1]);
    PROBE.with_borrow(|p| assert_eq!(p.staged, [false, true]));
    run.finish_save(2, 1, true)?;
    run.key_down(9);
    run.key_down(10);
    run.shutdown();
    run.shutdown();
    PROBE.with_borrow(|p| {
        let input: Vec<_> = p
            .events
            .iter()
            .filter(|e| e.1 == sdk::KEY_DOWN)
            .map(|e| (e.0, e.2, e.3))
            .collect();
        assert_eq!(input, [(0, 1, 7), (1, 1, 7), (1, 2, 9)]);
        assert!(p.events.contains(&(0, sdk::AFTER_SAVE, 1, 0)));
        let shutdown: Vec<_> = p
            .events
            .iter()
            .filter(|e| e.1 == sdk::SHUTDOWN)
            .map(|e| e.0)
            .collect();
        assert_eq!(shutdown, [1, 0]);
    });
    assert!(clients()[0].path(sdk::PACKAGE_ROOT).is_none());
    Ok(())
}

#[test]
fn disabling_all_packages_carries_opaque_sections_to_the_next_save() -> io::Result<()> {
    let run = Session::new(Vec::new(), sdk::CAN_WORLD | sdk::CAN_SAVE);
    let sections = vec![foreign("external/content", "test")];
    run.enter(1, Role::Host, Some(CAMPAIGN), sections.clone())?;
    assert_eq!(run.prepare_save(1, 1)?, sections);
    run.finish_save(1, 1, true)?;
    run.shutdown();
    Ok(())
}

#[test]
fn losing_local_authority_revokes_every_staged_write_before_guest_entry() -> io::Result<()> {
    let home = Profile::new();
    let app = session(&home, FULL)?;
    app.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
    edit(b"first host", b"second host");
    let staged = app.prepare_save(1, 7)?;
    app.enter(2, Role::Guest, Some(CAMPAIGN), staged)?;
    let [first, second] = clients();
    assert!(app.finish_save(1, 7, true).is_err());
    assert!(app.prepare_save(2, 8).is_err());
    for client in [first, second] {
        assert!(read_save(client, 2).is_none());
        assert!(client.store(Scope::Save(1), SCHEMA, Some(b"late")).is_err());
        assert!(
            client
                .store(Scope::Save(2), SCHEMA, Some(b"guest"))
                .is_err()
        );
        assert!(client.load(Scope::Campaign(2), SCHEMA).is_err());
    }
    app.enter(3, Role::Host, Some(CAMPAIGN), Sections::new())?;
    restored([Some(b""), Some(b"")]);
    // A new host can reuse a transaction number while a late notification
    // from the previous world is still in flight.
    edit(b"new first", b"new second");
    let published = app.prepare_save(3, 7)?;
    for success in [true, false] {
        assert!(app.finish_save(1, 7, success).is_err());
    }
    assert!(app.leave(2).is_err());
    app.finish_save(3, 7, true)?;
    assert_eq!(read_save(first, 3).unwrap(), b"new first");
    assert_eq!(read_save(second, 3).unwrap(), b"new second");
    app.enter(4, Role::Guest, Some(CAMPAIGN), published)?;
    restored([None, None]);
    for client in [first, second] {
        assert!(client.record_at(Scope::Save(3), 0).is_err());
        assert!(client.record_at(Scope::Save(4), 0).is_err());
        assert!(client.load(Scope::Campaign(4), SCHEMA).is_err());
    }
    PROBE.with_borrow(|probe| {
        for i in 0..2 {
            let transition = probe
                .events
                .iter()
                .filter(|e| {
                    e.0 == i && matches!(e.1, sdk::AFTER_SAVE | sdk::WORLD_LEAVE | sdk::WORLD_ENTER)
                })
                .skip(1)
                .take(3)
                .copied()
                .collect::<Vec<_>>();
            assert_eq!(
                transition,
                [
                    (i, sdk::AFTER_SAVE, 1, 0),
                    (i, sdk::WORLD_LEAVE, 1, 0),
                    (i, sdk::WORLD_ENTER, 2, 2)
                ]
            );
        }
    });
    app.shutdown();
    Ok(())
}

#[test]
fn busy_world_revokes_campaign_tickets_and_delayed_publication() -> io::Result<()> {
    let home = Profile::new();
    let app = session(&home, FULL)?;
    let client = clients()[0];
    app.enter_phase(
        &mut app.phase.lock().unwrap(),
        1,
        Role::Host,
        Some(CAMPAIGN),
        Sections::new(),
        Some(Local::open(&home.0, CAMPAIGN)?),
    )?;
    let ticket = client
        .store(Scope::Campaign(1), SCHEMA, Some(b"first"))
        .unwrap();
    let reader = app.storage.world.lock().unwrap();
    let local = reader.as_ref().unwrap().personal.as_ref().unwrap();
    local.completed(ticket);
    assert_eq!(local.status(ticket as i32), Some(1));
    let path = home.0.join(format!("Storage-{CAMPAIGN}.bin"));
    let original = std::fs::read(&path)?;
    // A concurrent edit passed its initial generation check, but the
    // owner leaves before the request reaches the publication worker.
    let world = (app.storage.generation.clone(), 1);
    app.leave(1)?;
    let delayed = local.queue(Some(world), |frames| {
        frames.clear();
        Ok(())
    })?;
    local.completed(delayed as u32);
    drop(reader);
    assert_eq!(std::fs::read(path)?, original);
    assert!(client.publication(ticket).is_err());
    assert!(client.publication(delayed as u32).is_err());
    assert!(client.load(Scope::Campaign(1), SCHEMA).is_err());
    assert_eq!(client.load(Scope::Profile, SCHEMA), Ok(None));
    app.shutdown();
    Ok(())
}

#[test]
fn profile_and_campaign_survive_verified_branches_and_reject_replacement() -> io::Result<()> {
    use sdk::storage::Publication;
    let home = Profile::new();
    let run = session(&home, FULL)?;
    let [a, b] = clients();
    let ticket = a.store(Scope::Profile, SCHEMA, Some(b"profile")).unwrap();
    run.storage.profile.as_ref().unwrap().completed(ticket);
    assert_eq!(a.publication(ticket), Ok(Publication::Published));
    assert_eq!(
        b.record(Scope::Profile, "gatekit/palette", "test")
            .unwrap()
            .unwrap()
            .bytes,
        b"profile"
    );
    assert_eq!(b.load(Scope::Profile, SCHEMA), Ok(None));
    let enter = |generation, id: &str| -> io::Result<()> {
        let local = Local::open(&home.0, id)?;
        run.enter_phase(
            &mut run.phase.lock().unwrap(),
            generation,
            Role::Host,
            Some(id),
            Sections::new(),
            Some(local),
        )
    };
    enter(1, CAMPAIGN)?;
    let ticket = b.store(Scope::Campaign(1), SCHEMA, Some(b"one")).unwrap();
    run.storage
        .world
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .personal
        .as_ref()
        .unwrap()
        .completed(ticket);
    assert_eq!(b.publication(ticket), Ok(Publication::Published));
    enter(2, "bbbbbbbb-1234-1234-1234-123456789abc")?;
    assert_eq!(b.load(Scope::Campaign(2), SCHEMA), Ok(None));
    assert!(b.store(Scope::Campaign(1), SCHEMA, None).is_err());
    enter(3, CAMPAIGN)?;
    assert_eq!(
        b.load(Scope::Campaign(3), SCHEMA),
        Ok(Some(b"one".to_vec()))
    );
    let path = home.0.join("Storage-profile.bin");
    std::fs::write(&path, b"foreign")?;
    let ticket = a.store(Scope::Profile, SCHEMA, None).unwrap();
    run.storage.profile.as_ref().unwrap().completed(ticket);
    assert_eq!(a.publication(ticket), Ok(Publication::Failed));
    assert_eq!(std::fs::read(path)?, b"foreign");
    assert!(Local::open(&home.0, "profile").is_err());
    run.shutdown();
    let clean = Profile::new();
    let run = session(&clean, FULL)?;
    assert_eq!(clients()[0].load(Scope::Profile, SCHEMA), Ok(None));
    run.shutdown();
    Ok(())
}

#[test]
fn two_owners_share_reads_but_only_change_their_own_records() -> io::Result<()> {
    use sdk::storage::Publication;
    let home = Profile::new();
    let run = session(&home, FULL)?;
    let [a, b] = clients();
    let profile = run.storage.profile.as_ref().unwrap();
    let public = Schema {
        public: true,
        ..SCHEMA
    };
    let scope = Scope::Profile;
    let publish = |owner: Client, schema, bytes: Option<&[u8]>| {
        let ticket = owner.store(scope, schema, bytes).unwrap();
        profile.completed(ticket);
        assert_eq!(owner.publication(ticket), Ok(Publication::Published));
    };
    publish(a, public, Some(b"public"));
    publish(b, SCHEMA, Some(b"internal"));
    let first = b.record(scope, "gatekit/palette", "test").unwrap().unwrap();
    let second = a.record(scope, "gatekit/arcana", "test").unwrap().unwrap();
    assert!(first.public);
    assert!(!second.public);
    assert_eq!(first.bytes, b"public");
    assert_eq!(second.bytes, b"internal");
    assert_eq!(
        b.store(scope, public, None),
        Err(sdk::storage::Error::UnknownSchema)
    );
    publish(b, SCHEMA, None);
    assert_eq!(b.load(scope, SCHEMA), Ok(None));
    assert_eq!(b.record(scope, "gatekit/palette", "test"), Ok(Some(first)));
    publish(b, public, Some(b"second public"));
    assert_eq!(a.load(scope, public), Ok(Some(b"public".to_vec())));
    assert_eq!(b.load(scope, public), Ok(Some(b"second public".to_vec())));
    run.shutdown();
    Ok(())
}

#[test]
fn foreign_read_does_not_transfer_write_authority() -> io::Result<()> {
    let home = Profile::new();
    let run = session(&home, FULL)?;
    run.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
    edit(b"host 1", b"host 2");
    run.prepare_save(1, 1)?;
    run.finish_save(1, 1, true)?;
    let [a, b] = clients();
    let entry = a
        .record(Scope::Save(1), "gatekit/arcana", "test")
        .unwrap()
        .unwrap();
    assert_eq!(entry.bytes, b"host 2");
    assert!(!entry.public);
    assert_eq!(a.record_at(Scope::Save(1), 1).unwrap(), Some(entry));
    assert_eq!(read_save(b, 1).unwrap(), b"host 2");
    assert_eq!(read_save(a, 1).unwrap(), b"host 1");
    run.leave(1)?;
    assert!(a.record_at(Scope::Save(1), 0).is_err());
    run.shutdown();
    Ok(())
}

impl Session {
    fn observe(&self, read: impl FnOnce() -> Option<world::Sample>) -> io::Result<()> {
        self.changed(|| {
            Some(world::Change {
                sample: read(),
                interrupted: false,
                resumed: world::Resume::None,
            })
        })
    }
}

#[test]
fn local_observations_follow_loads_without_granting_save_or_guest_access() -> io::Result<()> {
    let home = Profile::new();
    let run = session(&home, sdk::CAN_INPUT | sdk::CAN_WORLD)?;
    let mut fixture = world::tests::Fixture::local();
    for phase in [7, 16, 17, 21, 22, 23] {
        run.observe(|| fixture.phase(phase))?;
    }
    run.key_down(10);
    for phase in [18, 18, 16, 18, 21, 18] {
        if phase == 21 {
            fixture.server(true);
        }
        run.observe(|| fixture.phase(phase))?;
        if phase == 21 {
            fixture.server(false);
        }
    }
    run.key_down(11);
    for client in clients() {
        assert!(client.supports(sdk::CAN_WORLD));
        assert!(!client.supports(sdk::CAN_SAVE));
        assert!(read_save(client, 1).is_none());
        assert!(
            client
                .store(Scope::Save(1), SCHEMA, Some(b"unqualified"))
                .is_err()
        );
        assert!(client.read(sdk::CAMPAIGN, "", 0).is_none());
    }
    assert!(run.prepare_save(1, 1).is_err());
    // Running -> StartLoading -> Running, reusing the same addresses.
    run.observe(|| fixture.phase(22))?;
    run.key_down(12);
    run.observe(|| fixture.phase(18))?;
    assert!(run.leave(1).is_err());
    run.key_down(13);
    run.observe(|| None)?;
    run.observe(|| None)?;
    run.key_down(14);
    run.shutdown();
    assert!(run.observe(|| panic!("read after shutdown")).is_err());
    PROBE.with_borrow(|p| {
        let events: Vec<_> = p
            .events
            .iter()
            .filter(|e| e.0 == 1 && !matches!(e.1, sdk::READY | sdk::SHUTDOWN))
            .map(|e| (e.1, e.2, e.3))
            .collect();
        assert_eq!(
            events,
            [
                (sdk::KEY_DOWN, 0, 10),
                (sdk::WORLD_ENTER, 1, 1),
                (sdk::KEY_DOWN, 1, 11),
                (sdk::WORLD_LEAVE, 1, 0),
                (sdk::KEY_DOWN, 0, 12),
                (sdk::WORLD_ENTER, 2, 1),
                (sdk::KEY_DOWN, 2, 13),
                (sdk::WORLD_LEAVE, 2, 0),
                (sdk::KEY_DOWN, 0, 14),
            ]
        );
    });
    Ok(())
}

#[test]
fn an_entire_quickload_between_polls_retires_reused_identities() -> io::Result<()> {
    let home = Profile::new();
    let run = session(&home, sdk::CAN_INPUT | sdk::CAN_WORLD)?;
    let mut fixture = world::tests::Fixture::local();
    let sample = fixture.phase(18);
    run.observe(|| sample)?;
    run.changed(|| {
        Some(world::Change {
            sample,
            interrupted: true,
            resumed: world::Resume::None,
        })
    })?;
    run.changed(|| None)?;
    PROBE.with_borrow(|p| {
        let events = p
            .events
            .iter()
            .filter(|e| e.0 == 0 && e.1 != sdk::READY)
            .map(|e| (e.1, e.2))
            .collect::<Vec<_>>();
        assert_eq!(
            events,
            [
                (sdk::WORLD_ENTER, 1),
                (sdk::WORLD_LEAVE, 1),
                (sdk::WORLD_ENTER, 2)
            ]
        );
    });
    run.shutdown();
    Ok(())
}

#[test]
fn provider_reads_only_on_the_event_thread_outside_nested_delivery() -> io::Result<()> {
    let home = Profile::new();
    let run = session(&home, sdk::CAN_INPUT | sdk::CAN_WORLD)?;
    thread::scope(|scope| {
        scope.spawn(|| {
            assert!(run.observe(|| panic!("read from another thread")).is_err());
        });
    });
    run.observe(|| {
        assert!(run.observe(|| panic!("nested provider read")).is_err());
        None
    })?;
    run.shutdown();
    Ok(())
}

#[test]
fn input_only_session_cannot_claim_world_or_save_support() -> io::Result<()> {
    let home = Profile::new();
    let run = session(&home, sdk::CAN_INPUT)?;
    assert!(run.enter(1, Role::Host, None, Sections::new()).is_err());
    assert!(run.prepare_save(1, 1).is_err());
    assert!(!clients()[0].subscribe(sdk::KEY_DOWN, receive::<0>));
    run.key_down(1);
    PROBE.with_borrow(|p| assert_eq!(p.events.last(), Some(&(1, sdk::KEY_DOWN, 0, 1))));
    run.shutdown();
    Ok(())
}

#[test]
#[ignore = "loads the package extracted into GATEKIT_STORAGE_COUNTS"]
fn storage_counts_loads_branches_and_a_second_campaign() -> io::Result<()> {
    let home = Profile::new();
    let root = std::env::var_os("GATEKIT_STORAGE_COUNTS").unwrap();
    let pkg = packages::verify(Path::new(&root))?;
    assert_eq!(pkg.manifest.id, "example/storage-counts");
    let services = Arc::new(Services {
        storage: Arc::new(Hub::open(&home.0)),
        ..Services::fixture()
    });
    let ctx = open_context(&pkg, &home.0, services, FULL)?;
    crate::player::start(&pkg, ctx)?;
    let app = Session::new(vec![ctx], FULL);
    app.ready();
    let personal = |local: &Local| {
        let ticket = local.latest();
        local.completed(ticket);
        assert_eq!(local.status(ticket as i32), Some(1));
        local
            .read(|records| {
                Some(u64::from_le_bytes(
                    records.first()?.bytes().try_into().ok()?,
                ))
            })
            .unwrap()
    };
    let enter = |generation, campaign: &str, frames| -> io::Result<(u64, u64, Option<u64>)> {
        app.enter_phase(
            &mut app.phase.lock().unwrap(),
            generation,
            Role::Host,
            Some(campaign),
            frames,
            Some(Local::open(&home.0, campaign)?),
        )?;
        let profile = personal(app.storage.profile.as_ref().unwrap());
        let guard = app.storage.world.lock().unwrap();
        let world = guard.as_ref().unwrap();
        let visits = personal(world.personal.as_ref().unwrap());
        let saves = world
            .save
            .as_ref()
            .unwrap()
            .first()
            .map(|r| u64::from_le_bytes(r.bytes().try_into().unwrap()));
        Ok((profile, visits, saves))
    };
    assert_eq!(enter(1, CAMPAIGN, vec![])?, (1, 1, None));
    let branch_a = app.prepare_save(1, 1)?;
    app.finish_save(1, 1, true)?;
    let branch_b = app.prepare_save(1, 2)?;
    app.finish_save(1, 2, true)?;
    assert_eq!(enter(2, CAMPAIGN, branch_a.clone())?, (2, 2, Some(1)));
    assert_eq!(enter(3, CAMPAIGN, branch_b)?, (3, 3, Some(2)));
    assert_eq!(
        enter(4, "bbbbbbbb-1234-1234-1234-123456789abc", vec![])?,
        (4, 1, None)
    );
    assert_eq!(enter(5, CAMPAIGN, branch_a)?, (5, 4, Some(1)));
    app.shutdown();
    Ok(())
}

#[test]
#[ignore = "loads the Play Clock SDK DLL from GATEKIT_PLAY_CLOCK"]
fn play_clock_follows_one_verified_branch_and_preserves_an_unknown_section() -> io::Result<()> {
    let home = Profile::new();
    let root = std::env::var_os("GATEKIT_PLAY_CLOCK").expect("Set GATEKIT_PLAY_CLOCK");
    let pkg = packages::verify(Path::new(&root))?;
    assert_eq!(pkg.manifest.id, "gatekit/play-clock");
    let ctx = open_context(&pkg, &home.0, Arc::default(), FULL)?;
    crate::player::start(&pkg, ctx)?;
    let app = Session::new(vec![ctx], FULL);
    app.ready();
    let elapsed = || {
        let guard = app.storage.world.lock().unwrap();
        let frames = guard.as_ref()?.save.as_ref()?;
        Some(
            frames
                .first()
                .map(|frame| frame.bytes().to_vec())
                .unwrap_or_default(),
        )
    };
    app.enter(1, Role::Host, Some(CAMPAIGN), Sections::new())?;
    assert_eq!(elapsed(), Some(Vec::new()));
    let branch = app.prepare_save(1, 1)?;
    app.finish_save(1, 1, true)?;
    let accepted = elapsed().unwrap();
    assert_eq!(accepted.len(), 8);
    app.prepare_save(1, 2)?;
    app.finish_save(1, 2, false)?;
    assert_eq!(elapsed(), Some(accepted.clone()));
    app.enter(2, Role::Guest, Some(CAMPAIGN), branch.clone())?;
    assert_eq!(elapsed(), None);
    app.enter(3, Role::Host, Some(CAMPAIGN), branch)?;
    assert_eq!(elapsed(), Some(accepted));
    let unknown = vec![foreign(&ctx.id, "elapsed")];
    app.enter(4, Role::Host, Some(CAMPAIGN), unknown.clone())?;
    assert_eq!(elapsed(), Some(b"future".to_vec()));
    assert_eq!(app.prepare_save(4, 3)?, unknown);
    app.finish_save(4, 3, true)?;
    app.shutdown();
    let log = std::fs::read_to_string(ctx.home.join("plugin.log"))?;
    assert_eq!(log.matches("Saved play time").count(), 1);
    assert_eq!(log.matches("Loaded play time").count(), 2);
    Ok(())
}

fn batch(count: u32) -> Vec<u8> {
    (0..count).flat_map(u32::to_le_bytes).collect()
}

fn expected_batch(count: u32) -> Vec<u8> {
    (0..count)
        .flat_map(|n| (u64::from(n) * 2).to_le_bytes())
        .collect()
}

#[test]
#[ignore = "requires the compiled transform fixture in GATEKIT_WASM_PACKAGE"]
fn wasm_transform_batch_through_host() -> io::Result<()> {
    use crate::player::{start, wasm};
    let home = Profile::new();
    let root = std::env::var_os("GATEKIT_WASM_PACKAGE").expect("Set GATEKIT_WASM_PACKAGE");
    let pkg = packages::verify(Path::new(&root))?;
    assert!(pkg.manifest.builds.is_empty());
    let [import] = pkg.manifest.contracts.imports.as_slice() else {
        panic!("Expected one derived callback")
    };
    let op = import.contract();
    assert_eq!(op.operation, "fixture/test-provider/value.adjust");
    assert_eq!(op.generation, 1);
    let context = open_context(&pkg, &home.0, Arc::default(), 0)?;
    start(&pkg, context)?;
    let input = batch(8);
    let expected = expected_batch(8);
    let mut guard = context.guest.lock().unwrap();
    let guest = guard.as_mut().unwrap();
    let mut incompatible = op.clone();
    incompatible.generation += 1;
    assert!(
        guest
            .apply(&incompatible, &input, expected.len())?
            .is_none()
    );
    assert!(guest.apply(&op, &input, wasm::SCRATCH + 1).is_err());
    for _ in 0..10 {
        assert_eq!(guest.apply(&op, &input, expected.len())?.unwrap(), expected);
    }
    assert!(guest.apply(&op, &input, 1).is_err());
    assert!(guest.apply(&op, &input, expected.len())?.is_none());
    drop(guard);
    Session::new(vec![context], 0).shutdown();
    assert!(context.guest.lock().unwrap().is_none());
    Ok(())
}

mod code_reload;
mod costs;

mod native_services {
    use super::*;
    use crate::player::{exchange, start};
    use std::fs;

    include!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../sdk/examples/first/lamp.rs"
    ));

    fn samples() -> io::Result<[packages::Package; 2]> {
        let root =
            std::env::var_os("GATEKIT_NATIVE_PACKAGES").expect("Set GATEKIT_NATIVE_PACKAGES");
        let package = |name: &str| packages::verify(&Path::new(&root).join(name));
        let packages = [package("GateKit_First")?, package("GateKit_Second")?];
        assert!(packages::operations(&packages).blocked.is_empty());
        Ok(packages)
    }

    fn lamp_guest() -> io::Result<packages::Package> {
        let root = std::env::var_os("GATEKIT_NATIVE_PACKAGES").unwrap();
        packages::verify(&Path::new(&root).join("GateKit_LampGuest"))
    }

    fn services(packages: &[packages::Package]) -> Arc<Services> {
        let report = packages::operations(packages);
        assert!(report.blocked.is_empty(), "{:?}", report.blocked);
        Arc::new(Services {
            routes: exchange::Routes::resolve(&report),
            ..Services::fixture()
        })
    }

    #[test]
    #[ignore = "requires compiled GateKit_First, GateKit_Second and GateKit_LampGuest under GATEKIT_NATIVE_PACKAGES"]
    fn compiled_plugins_exchange_records_and_receive_the_completed_ticket() -> io::Result<()> {
        let home = Profile::new();
        let [first, second] = samples()?;
        let packages = [first, second, lamp_guest()?];
        let services = services(&packages);
        let mut plugins = Vec::new();
        for package in packages {
            let ctx = open_context(&package, &home.0, services.clone(), 0)?;
            start(&package, ctx)?;
            plugins.push(ctx);
        }
        let log = plugins[0].home.join("plugin.log");
        let run = Session::new(plugins, 0);
        run.ready();
        run.shutdown();
        let output = fs::read_to_string(log)?;
        for response in ["0.75", "0.25"] {
            assert_eq!(
                output
                    .matches(&format!("Suggested brightness {response}"))
                    .count(),
                1,
                "{output}"
            );
        }
        Ok(())
    }

    #[derive(Default)]
    struct Probe {
        client: Option<Client>,
        calls: usize,
        resolved: Option<(u64, usize)>,
        replies: Vec<f32>,
    }

    thread_local! { static STATE: RefCell<Probe> = RefCell::default(); }

    #[test]
    #[ignore = "needs compiled GateKit_LampGuest under GATEKIT_NATIVE_PACKAGES"]
    fn guest_registration_requires_the_exact_import() -> io::Result<()> {
        use crate::player::wasm::Guest;
        let guest = lamp_guest()?;
        let bytes = packages::pin(&guest)?.wasm(&guest.manifest)?;
        let mut requirements = guest.manifest.contracts;
        Guest::load(&bytes, &requirements)?;
        requirements.imports[0].generation += 1;
        assert!(Guest::load(&bytes, &requirements).is_err());
        requirements.imports.clear();
        assert!(Guest::load(&bytes, &requirements).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "requires native samples, GateKit_LampGuest and faulty_lamp.wasm under GATEKIT_NATIVE_PACKAGES"]
    fn guest_handler_retires_atomically_and_reload_publishes_only_valid_replacements()
    -> io::Result<()> {
        let home = Profile::new();
        let [first, _] = samples()?;
        let guest = lamp_guest()?;
        let services = services(&[first.clone(), guest.clone()]);
        let source = open_context(&first, &home.0, services.clone(), 0)?;
        let listener = open_context(&guest, &home.0, services.clone(), 0)?;
        STATE.replace(Probe::default());
        initialize(source, provide)?;
        exchange::verify(source)?;
        start(&guest, listener)?;
        let endpoints = [source, listener];
        let run = Session::new(endpoints.to_vec(), 0);
        let staged = super::code_reload::Staging::stage(&home, &guest)?;
        let client = STATE.with_borrow(|state| state.client.unwrap());
        let request = [0.5, 0.75].map(|brightness| lamp::Lamp {
            build: client.build(),
            brightness,
        });
        let apply = || {
            let submit = || sdk::submit!(client, lamp, &request);
            assert!(source.call(sdk::WORLD_ENTER, 1, submit).is_none());
            let ticket = source.call(sdk::READY, 0, submit).unwrap();
            exchange::drain(&endpoints, 0);
            STATE.with_borrow_mut(|state| {
                let values = std::mem::take(&mut state.replies);
                assert_eq!(state.resolved.take(), Some((ticket, values.len())));
                values
            })
        };
        assert_eq!(apply(), [0.25, 0.375]);
        let entry = guest.manifest.entry.as_deref().unwrap();
        let root = std::env::var_os("GATEKIT_NATIVE_PACKAGES").unwrap();
        staged.write(entry, fs::read(Path::new(&root).join("faulty_lamp.wasm"))?)?;
        run.reload(run.stage(&home.0, Some(&listener.id))?)?;
        assert!(apply().is_empty());
        let disabled = services.revision.load(Ordering::Acquire);
        assert!(apply().is_empty());
        assert_eq!(services.revision.load(Ordering::Acquire), disabled);
        let log = fs::read_to_string(listener.home.join("plugin.log"))?;
        assert_eq!(log.matches("disabled after guest fault").count(), 1);
        assert!(
            log.contains("gatekit/first/lamp.adjust v1 generation 2"),
            "{log}"
        );
        staged.write(entry, fs::read(guest.root.join(entry))?)?;
        run.reload(run.stage(&home.0, Some(&listener.id))?)?;
        assert_eq!(apply(), [0.25, 0.375]);
        staged.write(entry, b"invalid module")?;
        assert!(run.stage(&home.0, Some(&listener.id)).is_err());
        assert_eq!(listener.generation(), 3);
        assert_eq!(apply(), [0.25, 0.375]);
        listener.active.store(false, Ordering::Release);
        assert!(apply().is_empty());
        run.shutdown();
        Ok(())
    }

    #[test]
    #[ignore = "requires GATEKIT_NATIVE_PACKAGES and GATEKIT_RESPONDER with the two SDK responder builds"]
    fn native_responder_preserves_owner_and_rejects_stale_publication() -> io::Result<()> {
        use sha2::{Digest, Sha256};
        let root = std::env::var_os("GATEKIT_RESPONDER").unwrap();
        let root = Path::new(&root);
        let staging = std::env::var_os("GATEKIT_NATIVE_PACKAGES").unwrap();
        let staging = Path::new(&staging);
        let home = Profile::new();
        let [first, _] = samples()?;
        let second = packages::verify(&root.join("GateKit_Second"))?;
        let services = services(&[first.clone(), second.clone()]);
        let source = open_context(&first, &home.0, services.clone(), 0)?;
        let listener = open_context(&second, &home.0, services, 0)?;
        STATE.replace(Probe::default());
        initialize(source, provide)?;
        exchange::verify(source)?;
        start(&second, listener)?;
        let endpoints = [source, listener];
        let run = Session::new(endpoints.to_vec(), 0);
        let client = STATE.with_borrow(|state| state.client.unwrap());
        let request = [lamp::Lamp {
            brightness: 0.5,
            build: client.build(),
        }];
        let check = |expected| {
            let ticket = source
                .call(sdk::READY, 0, || sdk::submit!(client, lamp, &request))
                .unwrap();
            exchange::drain(&endpoints, 0);
            STATE.with_borrow_mut(|state| {
                assert_eq!(state.resolved.take(), Some((ticket, 1)));
                assert_eq!(std::mem::take(&mut state.replies), [expected]);
            });
        };
        let digest = format!("{:x}", Sha256::digest(fs::read(root.join("adjust.dll"))?));
        let stage = |image: &str| run.stage_responder(staging, &listener.id, image);
        let initial = listener.revision();
        check(0.25);
        assert!(stage(&"0".repeat(64)).is_err());
        let stale = stage("installed")?;
        let candidate = stage(&digest)?;
        check(0.25);
        let revision = run.replace_responder(candidate)?;
        assert!(run.replace_responder(stale).is_err());
        assert_ne!(listener.revision(), initial);
        assert_eq!(run.replace_responder(stage(&digest)?)?, revision);
        assert_eq!(listener.generation(), 2);
        check(0.125);
        assert_eq!(run.replace_responder(stage("installed")?)?, revision + 1);
        assert_eq!(listener.revision(), initial);
        check(0.25);
        let retained = reload::retained().unwrap();
        assert_eq!(retained.0, 1);
        assert!(retained.1 > 0);
        for _ in 0..64 {
            run.replace_responder(stage(&digest)?)?;
            check(0.125);
            run.replace_responder(stage("installed")?)?;
            check(0.25);
        }
        assert_eq!(reload::retained(), Some(retained));
        assert_eq!(listener.generation(), 131);
        eprintln!(
            "130 publications, {} retained responder image, {} mapped image bytes",
            retained.0, retained.1
        );
        run.shutdown();
        Ok(())
    }

    unsafe extern "C" fn provide(api: *const Api) -> i32 {
        let Some(client) = (unsafe { Client::new(api) }) else {
            return 1;
        };
        STATE.with_borrow_mut(|state| state.client = Some(client));
        let service = sdk::export_service!(lamp);
        i32::from(!client.provide(service) || !client.subscribe(sdk::RESOLVED, resolved))
    }

    unsafe extern "C" fn resolved(event: *const Event) {
        let ticket = unsafe { (*event).value };
        STATE.with_borrow_mut(|state| {
            if let Some(client) = state.client
                && let Some(values) = sdk::results!(client, lamp, ticket)
            {
                state.resolved = Some((ticket, values.len()));
                state
                    .replies
                    .extend(values.into_iter().map(|response| response.brightness));
            }
        });
    }

    unsafe extern "C" fn respond(api: *const Api) -> i32 {
        let Some(client) = (unsafe { Client::new(api) }) else {
            return 1;
        };
        i32::from(!client.respond(sdk::import_service!(lamp, "Lamp adjustment"), reject))
    }

    unsafe extern "C" fn reject(_: *const u8, _: usize, output: *mut u8, size: usize) -> i32 {
        STATE.with_borrow_mut(|state| state.calls += 1);
        if size == lamp::Adjustment::SIZE {
            // Even a complete, valid output must be discarded on rejection.
            let _ = lamp::Adjustment { brightness: 0.75 }
                .encode(unsafe { std::slice::from_raw_parts_mut(output, size) });
        }
        1
    }

    #[test]
    #[ignore = "requires GATEKIT_NATIVE_PACKAGES containing native samples and GateKit_LampGuest"]
    fn wasm_guest_answers_native_provider_and_reloads_without_an_installation_change()
    -> io::Result<()> {
        let [first, _] = samples()?;
        let root = std::env::var_os("GATEKIT_NATIVE_PACKAGES").unwrap();
        let guest = packages::verify(&Path::new(&root).join("GateKit_LampGuest"))?;
        let graph = packages::operations(&[first.clone(), guest.clone()]);
        assert!(graph.blocked.is_empty());
        assert_eq!(
            graph.dependencies("gatekit/lamp-guest").collect::<Vec<_>>(),
            ["gatekit/first"]
        );
        let home = Profile::new();
        let services = services(&[first.clone(), guest.clone()]);
        let source = open_context(&first, &home.0, services.clone(), 0)?;
        let listener = open_context(&guest, &home.0, services, 0)?;
        STATE.replace(Probe::default());
        initialize(source, provide)?;
        exchange::verify(source)?;
        start(&guest, listener)?;
        let endpoints = [source, listener];
        let session = Session::new(endpoints.to_vec(), 0);
        let _copy = super::code_reload::Staging::stage(&home, &guest)?;
        let client = STATE.with_borrow(|state| state.client.unwrap());
        let request = [lamp::Lamp {
            brightness: 0.5,
            build: client.build(),
        }];
        for expected in [1, 2] {
            assert_eq!(listener.generation(), expected);
            let ticket = source
                .call(sdk::READY, 0, || sdk::submit!(client, lamp, &request))
                .unwrap();
            exchange::drain(&endpoints, 0);
            STATE.with_borrow(|state| {
                assert_eq!(state.resolved, Some((ticket, 1)));
                assert_eq!(state.replies.as_slice(), vec![0.25; expected as usize]);
            });
            if expected == 1 {
                session.reload(session.stage(&home.0, None)?)?;
            }
        }
        assert_eq!(packages::verify(&guest.root)?.sha256, guest.sha256);
        session.shutdown();
        fs::remove_dir(&listener.home)?;
        Ok(())
    }

    #[test]
    #[ignore = "uses verified metadata for the two samples under GATEKIT_NATIVE_PACKAGES"]
    fn wrong_phase_rejection_and_expired_results_never_commit() -> io::Result<()> {
        let [first, second] = samples()?;
        let home = Profile::new();
        let services = services(&[first.clone(), second.clone()]);
        let source = open_context(&first, &home.0, services.clone(), 0)?;
        let listener = open_context(&second, &home.0, services, 0)?;
        STATE.replace(Probe::default());
        initialize(source, provide)?;
        initialize(listener, respond)?;
        exchange::verify(source)?;
        let client = STATE.with_borrow(|state| state.client.unwrap());
        let request = [lamp::Lamp {
            brightness: 0.5,
            build: client.build(),
        }];
        let submit = || sdk::submit!(client, lamp, &request);
        let endpoints = [source, listener];
        assert!(submit().is_none());
        assert!(source.call(sdk::KEY_DOWN, 1, submit).is_none());
        exchange::drain(&endpoints, 1);
        STATE.with_borrow(|state| assert_eq!(state.calls, 0));
        let ticket = source.call(sdk::READY, 1, submit).unwrap();
        STATE.with_borrow(|state| assert_eq!(state.calls, 0));
        exchange::drain(&endpoints, 1);
        STATE.with_borrow(|state| {
            assert_eq!(state.calls, 1);
            assert_eq!(state.resolved, Some((ticket, 0)));
        });
        assert!(
            source
                .call(sdk::RESOLVED, 1, || sdk::results!(client, lamp, ticket))
                .is_none()
        );
        Session::new(endpoints.to_vec(), 0).shutdown();
        Ok(())
    }
}
